//! `x`, and `wi` without a session, with real programs that echo what is typed.

use std::time::SystemTime;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};
use ratatui::layout::Rect;
use ratatui::style::Color;

use super::super::pane::tests::{
    LEFT, SCREEN, app, assert_sizes, claude, command, draw, feed, finish, focused, line, mouse,
    press, settle, shell_pane, term, typed, wait_for,
};
use super::super::{Content, NOTHING_TO_TYPE_INTO};
use super::*;
use crate::form::Form;
use crate::input::BareModifiers;
use crate::platform::descendants::start::Child;
use crate::platform::shell;
use crate::session::Launch;
use crate::sidebar::tests::project;
use crate::term::Status;
use crate::term::tree_tests::Tree;
use crate::tiling::PaneId;

fn key_at(app: &mut App, code: KeyCode, now: Instant) {
    app.handle_event_at(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
}

fn x_at(app: &mut App, now: Instant) {
    key_at(app, KeyCode::Char('x'), now);
}

/// Press `x` twice, as an answer to the warning.
fn x_twice(app: &mut App) {
    let now = Instant::now();
    x_at(app, now);
    x_at(app, now + REPEAT);
}

fn open(app: &mut App) -> WorkspaceId {
    let cwd = std::env::current_dir().unwrap();
    let program = shell::echoing_program().join(" ");
    let id = app.open(&cwd, Launch::new_session(), Some(&program));
    draw(app, SCREEN);
    id.unwrap()
}

/// Open a pane whose program has started another.
fn tree_pane(app: &mut App, tree: &Tree) -> PaneId {
    let areas = app.areas;
    let spawn = |size| Ok(Content::Term(tree.spawn(Child::Hidden, size)));
    app.shown_mut().open_pane("tree", &areas, spawn).unwrap()
}

fn until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
        app.tick();
    }
}

fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    let rows = 0..terminal.backend().buffer().area.height;
    let rows: Vec<String> = rows.map(|y| line(terminal, y)).collect();
    rows.join("\n")
}

fn notice(app: &App) -> String {
    app.notice(Instant::now()).unwrap_or_default().to_string()
}

#[test]
fn x_closes_the_focused_pane_and_ends_what_it_started() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let (closed, stays) = (Tree::new(), Tree::new());
    // In another workspace.
    let first = app.shown().id();
    tree_pane(&mut app, &stays);
    open(&mut app);
    let shown = self::claude(&app);
    let pane = tree_pane(&mut app, &closed);
    draw(&mut app, SCREEN);
    assert_eq!(focused(&app), pane);
    command(&mut app, "x");
    assert_eq!(app.shown().pane_count(), 1, "without asking");
    assert_eq!((focused(&app), app.mode), (shown, Mode::Command));
    assert_sizes(&app);
    until(&mut app, "the reaper", |app| app.closing.is_empty());
    assert!(closed.ended("program") && closed.ended("child"));

    typed(&mut app, "goes-on");
    wait_for(&mut app, shown, "goes-on");
    assert!(stays.running("program") && stays.running("child"));
    app.show(0);
    assert_eq!((app.shown().id(), app.shown().pane_count()), (first, 2));
    assert_ne!(term(&app, claude).status(), Status::Exited);
    // Quitting ends those too.
    finish(app);
    assert!(stays.ended("program") && stays.ended("child"));
}

#[test]
fn the_focus_falls_to_the_pane_focused_before() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let [b, c] = ["b", "c"].map(|name| shell_pane(&mut app, name));
    draw(&mut app, SCREEN);
    // Claude's is collapsed; it opens again beside the one left.
    command(&mut app, "k");
    assert_eq!(focused(&app), b);
    let seq = app.shown().view_seq();
    command(&mut app, "x");
    assert!(app.shown().view_seq() > seq, "redraws");
    assert_eq!(focused(&app), c);
    let tiles = app.shown().tiles(&app.areas);
    assert_eq!(tiles.iter().filter(|t| t.open).count(), 2);
    assert_sizes(&app);

    // Zoomed: the other comes back, not zoomed.
    command(&mut app, "z");
    assert!(app.shown().zoomed());
    command(&mut app, "x");
    assert_eq!((focused(&app), app.shown().zoomed()), (claude, false));
    assert_sizes(&app);
    finish(app);
}

/// Also when it closes itself, in the back.
#[test]
fn a_collapsed_or_covered_pane_closes_without_disturbing_the_others() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let [b, c, d] = ["b", "c", "d"].map(|name| shell_pane(&mut app, name));
    draw(&mut app, SCREEN);
    settle(&mut app, &[b, c]);
    let exit = |app: &mut App, id| {
        term(app, id).write(shell::end_echoing_program());
        until(app, "the pane to close", |app| {
            app.shown().pane(id).is_none()
        });
        draw(app, SCREEN);
        assert_sizes(app);
    };
    assert!(
        app.shown()
            .tiles(&app.areas)
            .iter()
            .any(|t| t.id == b && !t.open)
    );
    exit(&mut app, b);
    assert_eq!(focused(&app), d);
    // Behind a zoomed one, which stays zoomed while there is another.
    command(&mut app, "z");
    exit(&mut app, c);
    assert_eq!((focused(&app), app.shown().zoomed()), (d, true));
    command(&mut app, "zk");
    assert_eq!(focused(&app), claude);
    finish(app);
}

#[test]
fn a_drag_in_the_pane_being_closed_ends() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    // A selection being dragged, a finished one, and a drag that the program gets.
    for case in 0..3 {
        let shell = shell_pane(&mut app, "shell");
        draw(&mut app, SCREEN);
        settle(&mut app, &[shell]);
        feed(&app, shell, b"\x1b[2J\x1b[Hlower text");
        if case == 2 {
            feed(&app, shell, b"\x1b[?1002h\x1b[?1006h");
        }
        mouse(&mut app, MouseEventKind::Down(LEFT), 1, 21);
        mouse(&mut app, MouseEventKind::Drag(LEFT), 5, 21);
        if case == 1 {
            mouse(&mut app, MouseEventKind::Up(LEFT), 5, 21);
            assert!(!app.take_terminal_output().is_empty(), "copied");
        }
        assert_eq!(app.shown().selection().is_some(), case < 2);
        assert_eq!(app.shown().forwarding(), case == 2);
        app.mode = Mode::Command;
        press(&mut app, 'x', KeyModifiers::NONE);
        assert!(app.shown().selection().is_none() && !app.shown().forwarding());
        // The rest of it, before the next frame and after.
        mouse(&mut app, MouseEventKind::Drag(LEFT), 9, 25);
        draw(&mut app, SCREEN);
        mouse(&mut app, MouseEventKind::Drag(LEFT), 9, 5);
        mouse(&mut app, MouseEventKind::Up(LEFT), 9, 5);
        assert!(app.shown().selection().is_none());
        assert!(app.take_terminal_output().is_empty(), "nothing copied");
        assert_eq!(focused(&app), claude);
    }
    // One in another pane goes on.
    shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude]);
    feed(&app, claude, b"\x1b[2J\x1b[Hupper text");
    mouse(&mut app, MouseEventKind::Down(LEFT), 1, 1);
    let [_, shell] = [0, 1].map(|i| app.shown().panes()[i].id());
    app.shown_mut().focus_pane(shell);
    app.mode = Mode::Command;
    press(&mut app, 'x', KeyModifiers::NONE);
    mouse(&mut app, MouseEventKind::Drag(LEFT), 5, 1);
    mouse(&mut app, MouseEventKind::Up(LEFT), 5, 1);
    assert_eq!(app.take_terminal_output(), crate::clipboard::osc52("upper"));
    finish(app);
}

#[test]
fn a_session_needs_a_second_x() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    let second = open(&mut app);
    app.mode = Mode::Command;
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    x_at(&mut app, t0);
    let warning = app.notice(t0).unwrap().to_string();
    assert!(warning.contains("x again closes \u{201c}"), "{warning}");
    assert!(warning.ends_with(", ending Claude"), "{warning}");
    // A held key isn't an answer.
    for n in 1..20 {
        x_at(&mut app, ms(n * 50));
    }
    assert_eq!(app.workspaces.len(), 2);
    // Nor is one after the warning went.
    x_at(&mut app, ms(5100));
    assert_eq!(app.workspaces.len(), 2);
    assert!(app.notice(ms(5100)).is_some(), "it warns again");
    x_at(&mut app, ms(5700));
    assert_eq!(app.shown().id(), first);
    assert!(app.notice(ms(5700)).is_none());
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, false));
    // Straight on: the one shown now asks for itself.
    x_at(&mut app, ms(6300));
    assert_eq!(app.workspaces.len(), 1);
    assert!(app.notice(ms(6300)).is_some());
    assert!(!app.close_workspace(second), "gone already");
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    finish(app);
}

#[test]
fn anything_else_takes_the_warning_back() {
    let mut app = app(80, 12);
    let shell = shell_pane(&mut app, "shell");
    command(&mut app, "k");
    let click = |kind| {
        Event::Mouse(ratatui::crossterm::event::MouseEvent {
            kind,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        })
    };
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let mut t = Instant::now();
    let others = [
        key(KeyCode::Char('g')),
        key(KeyCode::Char('?')),
        key(KeyCode::Char('i')),
        click(MouseEventKind::Down(LEFT)),
        Event::Paste("p".into()),
    ];
    for event in others {
        app.mode = Mode::Command;
        x_at(&mut app, t);
        let warning = app.notice(t).unwrap().to_string();
        let ending = "ending Claude and 1 pane beside it";
        assert!(warning.contains(ending), "{warning}");
        app.handle_event_at(event.clone(), t);
        assert_ne!(app.notice(t), Some(&warning[..]), "{event:?}");
        app.mode = Mode::Command;
        x_at(&mut app, t + REPEAT);
        assert_eq!(app.workspaces.len(), 1, "{event:?}");
        t += Duration::from_secs(60);
    }
    // A double tap of Ctrl.
    app.set_bare_modifiers(BareModifiers::Reported, t);
    app.mode = Mode::Command;
    x_at(&mut app, t);
    for kind in [KeyEventKind::Press, KeyEventKind::Release].repeat(2) {
        let code = KeyCode::Modifier(ModifierKeyCode::LeftControl);
        let mut key = KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind);
        if kind == KeyEventKind::Press {
            key.modifiers = KeyModifiers::CONTROL;
        }
        app.handle_event_at(Event::Key(key), t);
    }
    assert_eq!((app.mode, app.notice(t)), (Mode::Insert, None));

    // Moving the mouse, letting go of a key and output don't.
    app.mode = Mode::Command;
    t += Duration::from_secs(60);
    x_at(&mut app, t);
    app.handle_event_at(click(MouseEventKind::Moved), t);
    let up = KeyEvent::new_with_kind(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    app.handle_event_at(Event::Key(up), t);
    app.tick();
    assert!(app.shown().pane(shell).is_some());
    x_at(&mut app, t + REPEAT);
    assert!(app.current().is_none());
    finish(app);
}

/// Nothing is lost by closing it, so it isn't asked for.
#[test]
fn an_exited_claude_closes_at_once_unless_a_pane_beside_it_runs() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    settle(&mut app, &[claude]);
    term(&app, claude).write(shell::end_echoing_program());
    until(&mut app, "its exit", |app| {
        app.shown().term().status() == Status::Exited
    });
    assert_eq!(app.shown().pane_count(), 2, "Claude's stays");
    command(&mut app, "kx");
    let warning = notice(&app);
    assert!(warning.contains("Claude has exited"), "{warning}");
    assert_eq!(app.workspaces.len(), 1);
    app.shown_mut().focus_pane(shell);
    command(&mut app, "x");
    assert_eq!((focused(&app), app.shown().pane_count()), (claude, 1));
    command(&mut app, "x");
    assert!(app.current().is_none());
    finish(app);
}

#[test]
fn x_in_the_sidebar_closes_the_session_selected() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    app.shown_mut().set_task("idb");
    let second = open(&mut app);
    app.sidebar
        .set_projects(vec![project("one", &[("a", "ida"), ("b", "idb")])]);
    app.refresh_sidebar();
    command(&mut app, "hg");
    for (key, expected) in [
        ("x", NOTHING_SELECTED),
        ("jx", "\u{201c}a\u{201d} isn't open"),
    ] {
        command(&mut app, key);
        assert_eq!(notice(&app), expected);
    }
    assert_eq!(app.workspaces.len(), 2);
    // The task `b`, in the background; the focus stays in the sidebar.
    command(&mut app, "j");
    x_twice(&mut app);
    assert!(app.workspaces.iter().all(|w| w.id() != first));
    assert_eq!(app.shown().id(), second);
    assert!(app.sidebar_focused());
    assert!(app.preview().is_some(), "no longer open, so previewed");

    // A subagent is part of its session.
    app.shown_mut().change_column(|c| {
        let line = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        let records = crate::transcript::parse_line(line);
        let agent_id = "agent".to_string();
        let update = crate::transcript::Update::Records { agent_id, records };
        c.apply(vec![update], SystemTime::now());
    });
    command(&mut app, "sx");
    assert_eq!(notice(&app), NOT_A_SUBAGENT);
    assert_eq!(app.workspaces.len(), 1);
    finish(app);
}

fn colours(terminal: &Terminal<TestBackend>, at: Rect) -> Color {
    terminal.backend().buffer()[(at.right() - 1, at.y)].fg
}

#[test]
fn without_a_session_wi_stays_usable() {
    let mut app = app(80, 12);
    app.sidebar
        .set_projects(vec![project("one", &[("alpha", "ida")])]);
    app.mode = Mode::Command;
    x_twice(&mut app);
    assert!(app.workspaces.is_empty());
    let state = |app: &App| (app.mode, app.sidebar_focused());
    let empty = (Mode::Command, true);
    assert_eq!(state(&app), empty);
    app.set_bare_modifiers(BareModifiers::NotReported("test"), Instant::now());
    app.notices = Default::default();
    // Not on a task, whose preview would lie over it.
    command(&mut app, "g");

    // The sidebar has its own column, lies over the panes, or fills the window.
    for width in [200, 80, 41, 20, 1] {
        for height in [40, 24, 3, 1] {
            let screen = Rect::new(0, 0, width, height);
            let drawn = draw(&mut app, screen);
            if width < 80 || height < 24 {
                continue;
            }
            let all = screen_text(&drawn);
            assert!(all.contains("No session"), "{all}");
            assert!(!all.contains("orchestrator"), "{all}");
            let hints = " COMMAND   q quit · N new task · ⏎ open/fold · v read · j/k move · ^d/^u ";
            let status = line(&drawn, height - 1);
            assert!(status.starts_with(hints), "{status}");
            assert!(!status.contains("session"), "no id: {status}");
            assert_eq!(colours(&drawn, app.areas.sidebar), Color::Yellow);
            assert_eq!(colours(&drawn, app.areas.main), Color::DarkGray);
            assert_eq!(colours(&drawn, app.areas.subagents), Color::DarkGray);
        }
    }
    draw(&mut app, SCREEN);
    let key = app.frame_key();
    app.tick();
    assert_eq!(app.frame_key(), key, "nothing redraws");

    // There is nothing to type into.
    let now = Instant::now();
    for code in [KeyCode::Char('i'), KeyCode::Esc] {
        key_at(&mut app, code, now);
        assert_eq!(app.notice(now), Some(NOTHING_TO_TYPE_INTO));
        assert_eq!(state(&app), empty);
        app.notices = Default::default();
    }
    press(&mut app, 'a', KeyModifiers::CONTROL);
    assert_eq!(notice(&app), NOTHING_TO_TYPE_INTO);
    app.toggle_mode(now);
    assert_eq!(state(&app), empty);
    command(&mut app, "hlsSfzx19");
    press(&mut app, 'd', KeyModifiers::CONTROL);
    app.handle_event(Event::Paste("p".into()));
    assert_eq!(notice(&app), "Paste ignored in COMMAND mode");
    for column in [5, 60, 100] {
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::ScrollUp,
            MouseEventKind::Down(LEFT),
            MouseEventKind::Drag(LEFT),
            MouseEventKind::Up(LEFT),
        ] {
            mouse(&mut app, kind, column, 10);
        }
    }
    assert_eq!(state(&app), empty);

    // The preview, the viewer and the form work over it.
    command(&mut app, "gj");
    assert!(app.preview().is_some());
    assert!(screen_text(&draw(&mut app, SCREEN)).contains(" preview "));
    mouse(&mut app, MouseEventKind::Down(LEFT), 60, 10);
    mouse(&mut app, MouseEventKind::Up(LEFT), 60, 10);
    assert_eq!(state(&app), empty);
    command(&mut app, "v");
    assert!(app.viewer().is_some());
    mouse(&mut app, MouseEventKind::Down(LEFT), 60, 10);
    app.tick();
    draw(&mut app, SCREEN);
    command(&mut app, "i");
    assert!(app.viewer().is_none());
    assert_eq!(state(&app), empty);
    command(&mut app, "N");
    assert!(app.form().is_some_and(|f: &Form| !f.wants_scan()));
    draw(&mut app, SCREEN);
    app.form = None;
    assert_eq!(state(&app), empty);

    // And so does opening one again.
    open(&mut app);
    assert_eq!((app.workspaces.len(), app.sidebar_focused()), (1, false));
    let pane = claude(&app);
    typed(&mut app, "again");
    wait_for(&mut app, pane, "again");
    app.mode = Mode::Command;
    x_twice(&mut app);
    press(&mut app, 'q', KeyModifiers::NONE);
    assert!(app.should_quit());
    finish(app);
}

/// A shell that ends takes its pane along; one in the background too. Typing goes on in the pane
/// focused before.
#[test]
fn a_pane_closes_when_its_program_ends() {
    let mut app = app(80, 12);
    let background = Tree::new();
    tree_pane(&mut app, &background);
    open(&mut app);
    let shown = self::claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[shown, shell]);
    app.mode = Mode::Insert;
    term(&app, shell).write(shell::end_echoing_program());
    until(&mut app, "the pane to close", |app| {
        app.shown().pane_count() == 1
    });
    assert_eq!((focused(&app), app.mode), (shown, Mode::Insert));
    typed(&mut app, "goes-on");
    wait_for(&mut app, shown, "goes-on");
    let other = app.workspaces[0].term();
    assert!(!other.parser().screen().contents().contains("goes-on"));

    background.end_program();
    until(&mut app, "the one in the background", |app| {
        app.workspaces[0].pane_count() == 1 && app.closing.is_empty()
    });
    assert!(background.ended("child"));
    assert_eq!(app.workspaces.len(), 2);
    finish(app);
}
