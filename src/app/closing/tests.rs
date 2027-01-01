//! `x` and `X`, and `wi` without a session, with real programs that echo what is typed.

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
use crate::sidebar::Row;
use crate::sidebar::tests::project;
use crate::term::Status;
use crate::term::tree_tests::Tree;
use crate::tiling::PaneId;

pub(in crate::app) fn key_at(app: &mut App, code: KeyCode, now: Instant) {
    app.handle_event_at(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
}

pub(in crate::app) fn end_at(app: &mut App, now: Instant) {
    key_at(app, KeyCode::Char('X'), now);
}

/// Press `X` twice, as an answer to the warning.
fn end_twice(app: &mut App) {
    let now = Instant::now();
    end_at(app, now);
    end_at(app, now + REPEAT);
}

/// Select the row of session `id` in the sidebar, in COMMAND.
pub(in crate::app) fn select(app: &mut App, id: WorkspaceId) {
    app.mode = Mode::Command;
    app.focus_sidebar();
    press(app, 'g', KeyModifiers::NONE);
    let rows = app.sidebar.rows();
    let at = rows.iter().position(|r| r.workspace == Some(id)).unwrap();
    app.sidebar.select(at);
}

pub(in crate::app) fn enter(app: &mut App) {
    key_at(app, KeyCode::Enter, Instant::now());
}

fn row(app: &App, id: WorkspaceId) -> Row {
    let mut rows = app.sidebar.rows().iter();
    rows.find(|r| r.workspace == Some(id)).unwrap().clone()
}

pub(in crate::app) fn add_agent(app: &mut App) {
    app.shown_mut().change_column(|c| {
        let line = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        let records = crate::transcript::parse_line(line);
        let agent_id = "agent".to_string();
        let update = crate::transcript::Update::Records { agent_id, records };
        c.apply(vec![update], SystemTime::now());
    });
}

fn contents(app: &App, id: WorkspaceId) -> String {
    let term = app.session(id).unwrap().term();
    term.parser().screen().contents()
}

pub(in crate::app) fn open(app: &mut App) -> WorkspaceId {
    let cwd = std::env::current_dir().unwrap();
    let program = shell::echoing_program().join(" ");
    let id = app.open(&cwd, Launch::new_session(), Some(&program));
    draw(app, SCREEN);
    id.unwrap()
}

/// Open a pane whose program has started another.
pub(in crate::app) fn tree_pane(app: &mut App, tree: &Tree) -> PaneId {
    let areas = app.areas;
    let spawn = |size| Ok(Content::Term(tree.spawn(Child::Hidden, size)));
    app.shown_mut()
        .open_pane("tree", "".as_ref(), &areas, spawn)
        .unwrap()
}

pub(in crate::app) fn until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
        app.tick();
    }
}

pub(in crate::app) fn screen_text(terminal: &Terminal<TestBackend>) -> String {
    let rows = 0..terminal.backend().buffer().area.height;
    let rows: Vec<String> = rows.map(|y| line(terminal, y)).collect();
    rows.join("\n")
}

pub(in crate::app) fn notice(app: &App) -> String {
    app.notice(Instant::now()).unwrap_or_default().to_string()
}

#[test]
fn capital_x_closes_the_focused_pane_and_ends_what_it_started() {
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
    command(&mut app, "X");
    assert_eq!(app.shown().pane_count(), 1, "without asking");
    assert!(app.shown().hidden_panes().is_empty());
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
    // `x` does the same to the focus.
    assert_eq!(app.shown().hidden_panes()[0].id(), b);
    command(&mut app, "X");
    assert_eq!(app.shown().hidden_panes().len(), 1);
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
fn a_drag_in_the_pane_being_hidden_or_closed_ends() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    // A selection being dragged, a finished one, and a drag that the program gets.
    for (case, key) in [(0, 'x'), (1, 'x'), (2, 'x'), (0, 'X'), (1, 'X'), (2, 'X')] {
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
        // The last one was let go.
        press(&mut app, '?', KeyModifiers::NONE);
        press(&mut app, key, KeyModifiers::NONE);
        assert!(app.shown().pane(shell).is_none());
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
fn ending_a_session_needs_a_second_press() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    let second = open(&mut app);
    app.mode = Mode::Command;
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    end_at(&mut app, t0);
    let warning = app.notice(t0).unwrap().to_string();
    assert!(
        warning.contains("X again, or holding it, ends \u{201c}"),
        "{warning}"
    );
    assert!(warning.ends_with(", with Claude"), "{warning}");
    // A held key isn't an answer.
    for n in 1..20 {
        end_at(&mut app, ms(n * 50));
    }
    assert_eq!(app.workspaces.len(), 2);
    // Nor is one after the warning went.
    end_at(&mut app, ms(5100));
    assert_eq!(app.workspaces.len(), 2);
    assert!(app.notice(ms(5100)).is_some(), "it warns again");
    end_at(&mut app, ms(5700));
    assert_eq!(app.shown().id(), first);
    assert!(app.notice(ms(5700)).is_none());
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, false));
    // Straight on: the one shown now asks for itself.
    end_at(&mut app, ms(6300));
    assert_eq!(app.workspaces.len(), 1);
    assert!(app.notice(ms(6300)).is_some());
    assert!(!app.close_workspace(second), "gone already");
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    finish(app);
}

/// An event of the `X` key, as a terminal that reports releases sends it.
pub(in crate::app) fn x_key(app: &mut App, c: char, kind: KeyEventKind, now: Instant) {
    let key = KeyEvent::new_with_kind(KeyCode::Char(c), KeyModifiers::NONE, kind);
    app.handle_event_at(Event::Key(key), now);
}

/// A session that is shown after another with a pane beside Claude's, in COMMAND. With `releases`
/// the terminal reports them.
fn two_sessions(releases: bool) -> App {
    let mut app = app(80, 12);
    shell_pane(&mut app, "shell");
    open(&mut app);
    app.mode = Mode::Command;
    if releases {
        x_key(&mut app, 'i', KeyEventKind::Release, Instant::now());
    }
    app
}

/// Whatever the delay before a key repeats and the rate at which it does, and once only.
#[test]
fn holding_capital_x_ends_the_session() {
    for (releases, delay, rate) in [
        (true, 250, 30),
        (true, 500, 30),
        (true, 1000, 30),
        (true, 500, 400),
        (false, 400, 80),
    ] {
        let mut app = two_sessions(releases);
        let second = app.shown().id();
        let t0 = Instant::now();
        let mut ms = 0;
        let mut ended = None;
        while ms < 4000 {
            end_at(&mut app, t0 + Duration::from_millis(ms));
            if app.session(second).is_none() {
                ended.get_or_insert(ms);
            }
            ms += if ms == 0 { delay } else { rate };
        }
        let ended = ended.expect("it ends");
        assert!(
            (1000..1000 + rate).contains(&ended),
            "{delay} {rate}: {ended}"
        );
        assert_eq!((app.workspaces.len(), app.shown().pane_count()), (1, 2));
        assert!(app.confirm_end.is_none(), "nothing asked of the next one");
        finish(app);
    }
}

#[test]
fn letting_go_of_capital_x_leaves_the_warning_up() {
    let mut app = two_sessions(true);
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    for n in [0, 500, 600, 700, 900] {
        end_at(&mut app, ms(n));
    }
    x_key(&mut app, 'X', KeyEventKind::Release, ms(950));
    app.tick_at(ms(3000));
    assert_eq!(app.workspaces.len(), 2);
    assert!(app.notice(ms(3000)).unwrap().contains("or holding it"));
    // A separate one is the answer.
    end_at(&mut app, ms(3000));
    assert_eq!(app.workspaces.len(), 1);

    // Held when the window loses the focus, which may take the release: nothing comes in any more.
    open(&mut app);
    app.mode = Mode::Command;
    end_at(&mut app, ms(10_000));
    end_at(&mut app, ms(10_500));
    app.handle_event_at(Event::FocusLost, ms(10_600));
    app.tick_at(ms(12_000));
    assert_eq!(app.workspaces.len(), 2);
    end_at(&mut app, ms(12_500));
    assert_eq!(app.workspaces.len(), 1, "a press of its own");
    finish(app);
}

/// Then it repeats as `x`, which would hide the session.
#[test]
fn letting_go_of_shift_first_is_not_x() {
    let mut app = two_sessions(true);
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    end_at(&mut app, ms(0));
    end_at(&mut app, ms(500));
    for n in [530, 560, 1100] {
        key_at(&mut app, KeyCode::Char('x'), ms(n));
    }
    assert!(app.hidden.is_empty() && app.confirm_end.is_some());
    // Other keys aren't ignored with it, such as a bare Ctrl.
    app.set_bare_modifiers(BareModifiers::Reported, ms(1110));
    for kind in [KeyEventKind::Press, KeyEventKind::Release].repeat(2) {
        let code = KeyCode::Modifier(ModifierKeyCode::LeftControl);
        let key = KeyEvent::new_with_kind(code, KeyModifiers::CONTROL, kind);
        app.handle_event_at(Event::Key(key), ms(1110));
    }
    assert_eq!(app.mode, Mode::Insert, "a double tap");
    app.mode = Mode::Command;
    x_key(&mut app, 'x', KeyEventKind::Release, ms(1110));
    end_at(&mut app, ms(1120));
    key_at(&mut app, KeyCode::Char('x'), ms(1125));
    assert!(app.hidden.is_empty() && app.confirm_end.is_some());
    // With Shift back it is held from then on.
    end_at(&mut app, ms(1130));
    end_at(&mut app, ms(2100));
    assert_eq!(app.workspaces.len(), 2);
    x_key(&mut app, 'x', KeyEventKind::Release, ms(2110));
    key_at(&mut app, KeyCode::Char('x'), ms(2300));
    assert_eq!(app.hidden.len(), 1, "a press of its own");
    finish(app);
}

/// One pane, and nothing of what is left.
#[test]
fn holding_capital_x_on_a_pane_or_an_exited_claude_acts_once() {
    for releases in [true, false] {
        let mut app = app(80, 12);
        let claude = claude(&app);
        for name in ["b", "c"] {
            shell_pane(&mut app, name);
        }
        app.mode = Mode::Command;
        if releases {
            x_key(&mut app, 'i', KeyEventKind::Release, Instant::now());
        }
        let hold = |app: &mut App, from: Instant| {
            for n in [0, 490, 520, 1000, 1400, 1800, 2200] {
                end_at(app, from + Duration::from_millis(n));
            }
        };
        let t0 = Instant::now();
        hold(&mut app, t0);
        assert_eq!(app.shown().pane_count(), 2);
        hold(&mut app, t0 + Duration::from_secs(10));
        assert_eq!((app.shown().pane_count(), focused(&app)), (1, claude));
        assert!(app.confirm_end.is_none());

        let second = open(&mut app);
        term(&app, self::claude(&app)).write(shell::fail_echoing_program());
        until(&mut app, "its exit", |app| {
            app.shown().term().status() == Status::Exited
        });
        app.mode = Mode::Command;
        hold(&mut app, t0 + Duration::from_secs(20));
        assert!(app.session(second).is_none());
        assert_eq!(app.workspaces.len(), 1);
        finish(app);
    }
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
        Event::Key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::ALT)),
        click(MouseEventKind::Down(LEFT)),
        Event::Paste("p".into()),
    ];
    for event in others {
        app.mode = Mode::Command;
        end_at(&mut app, t);
        let warning = app.notice(t).unwrap().to_string();
        let ending = "with Claude and 1 pane beside it";
        assert!(warning.contains(ending), "{warning}");
        app.handle_event_at(event.clone(), t);
        assert_ne!(app.notice(t), Some(&warning[..]), "{event:?}");
        app.mode = Mode::Command;
        end_at(&mut app, t + REPEAT);
        assert_eq!(app.workspaces.len(), 1, "{event:?}");
        t += Duration::from_secs(60);
    }
    // A double tap of Ctrl.
    app.set_bare_modifiers(BareModifiers::Reported, t);
    app.mode = Mode::Command;
    end_at(&mut app, t);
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
    end_at(&mut app, t);
    app.handle_event_at(click(MouseEventKind::Moved), t);
    let up = KeyEvent::new_with_kind(
        KeyCode::Char('X'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    app.handle_event_at(Event::Key(up), t);
    app.tick();
    assert!(app.shown().pane(shell).is_some());
    // A capital comes with Shift from some terminals, without it from others.
    let shifted = KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT);
    app.handle_event_at(Event::Key(shifted), t + REPEAT);
    assert!(app.current().is_none() && app.hidden.is_empty());
    finish(app);
}

/// Also with `x`, which then does what it does.
#[test]
fn x_takes_the_warning_back_and_hides() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    app.mode = Mode::Command;
    let t = Instant::now();
    end_at(&mut app, t);
    key_at(&mut app, KeyCode::Char('x'), t + REPEAT);
    assert!(app.confirm_end.is_none());
    assert_eq!((app.workspaces.len(), app.hidden.len()), (0, 1));
    let said = app.notice(t + REPEAT).unwrap();
    assert!(said.contains("is hidden: \u{23ce} on it"), "{said}");
    // The next one only warns.
    end_at(&mut app, t + 2 * REPEAT);
    assert!(app.session(first).is_some());
    finish(app);
}

/// Nothing is lost by closing it, so it isn't asked for.
#[test]
fn an_exited_claude_closes_at_once_unless_a_pane_beside_it_runs() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    settle(&mut app, &[claude]);
    term(&app, claude).write(shell::fail_echoing_program());
    until(&mut app, "its exit", |app| {
        app.shown().term().status() == Status::Exited
    });
    assert_eq!(app.shown().pane_count(), 2, "Claude's stays");
    let hidden = app.shown().id();
    command(&mut app, "kX");
    let warning = notice(&app);
    assert!(warning.contains("Claude has exited"), "{warning}");
    assert_eq!(app.workspaces.len(), 1);
    app.shown_mut().focus_pane(shell);
    // Hidden it runs on, so `X` still asks, and `x` hides the agent instead of closing it.
    // Not straight after `X`: that could be the same key with Shift let go.
    command(&mut app, "gx");
    assert_eq!((focused(&app), app.shown().pane_count()), (claude, 1));
    command(&mut app, "X");
    let warning = notice(&app);
    assert!(
        warning.ends_with("1 hidden pane (Claude has exited)"),
        "{warning}"
    );
    command(&mut app, "gx");
    assert!(app.current().is_none() && app.hidden.len() == 1);
    // Another key, as after `X` above.
    command(&mut app, "g");
    select(&mut app, hidden);
    end_twice(&mut app);
    assert!(app.current().is_none() && app.hidden.is_empty());
    finish(app);
}

#[test]
fn capital_x_in_the_sidebar_ends_the_session_selected() {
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
        ("X", NOTHING_SELECTED),
        ("jx", "\u{201c}a\u{201d} isn't open"),
        ("X", "\u{201c}a\u{201d} isn't open"),
    ] {
        command(&mut app, key);
        assert_eq!(notice(&app), expected);
    }
    assert_eq!(app.workspaces.len(), 2);
    // The task `b`, in the background; the focus stays in the sidebar.
    command(&mut app, "j");
    end_twice(&mut app);
    assert!(app.session(first).is_none());
    assert_eq!(app.shown().id(), second);
    assert!(app.sidebar_focused());
    assert!(app.preview().is_some(), "no longer open, so previewed");

    // A subagent is part of its session.
    add_agent(&mut app);
    for key in ["sx", "X"] {
        command(&mut app, key);
        assert_eq!(notice(&app), NOT_A_SUBAGENT);
        app.notices = Default::default();
    }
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
    end_twice(&mut app);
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
    command(&mut app, "hlsSfzxX19");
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
    end_twice(&mut app);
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

/// It leaves the screen and its number, goes on, and comes back last, as it was but for the size.
#[test]
fn a_hidden_session_goes_on_and_comes_back_as_it_was() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    let claude = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[claude, shell]);
    feed(&app, shell, "line\r\n".repeat(100).as_bytes());
    term(&app, shell).scroll(10);
    let scrolled = term(&app, shell).parser().screen().scrollback();
    add_agent(&mut app);
    let second = open(&mut app);
    let third = open(&mut app);
    app.show(0);
    draw(&mut app, SCREEN);
    app.shown_mut().focus_pane(claude);
    command(&mut app, "zx");
    assert_eq!(app.shown().id(), second, "the one after it is shown");
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, false));
    command(&mut app, "3");
    assert_eq!(app.shown().id(), second, "only two have a number");
    command(&mut app, "2");
    assert_eq!(app.shown().id(), third);
    assert!(row(&app, first).hidden && !row(&app, second).hidden);
    assert!(app.closing.is_empty());

    // It reads on, and neither its output nor the window's size touches it.
    let size = app.session(first).unwrap().term().resized();
    let larger = Rect::new(0, 0, 130, 50);
    draw(&mut app, larger);
    let write = |app: &App, text: &[u8]| {
        let hidden = app.session(first).unwrap().term();
        hidden.write(text.to_vec());
    };
    write(&app, b"while-hidden\r");
    until(&mut app, "its output", |app| {
        contents(app, first).contains("while-hidden")
    });
    assert_eq!(app.session(first).unwrap().term().resized(), size);
    let copy = b"\x1b]52;c;aGk=\x07";
    let hidden = app.session(first).unwrap().term();
    hidden.parser().process(copy);
    app.tick();

    select(&mut app, first);
    enter(&mut app);
    assert_eq!(
        (app.shown().id(), app.shown),
        (first, 2),
        "after the others"
    );
    assert!(app.hidden.is_empty() && !row(&app, first).hidden);
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, false));
    draw(&mut app, larger);
    assert_sizes(&app);
    assert!(app.take_terminal_output().is_empty(), "nothing copied");
    assert_eq!((focused(&app), app.shown().zoomed()), (claude, true));
    assert_eq!(app.shown().column().agents().len(), 1);
    assert_eq!(term(&app, shell).parser().screen().scrollback(), scrolled);
    // The console may be repainting for the new size.
    wait_for(&mut app, claude, "while-hidden");
    typed(&mut app, "goes-on");
    wait_for(&mut app, claude, "goes-on");
    assert_ne!(term(&app, shell).status(), Status::Exited);
    finish(app);
}

#[test]
fn hiding_the_last_session_leaves_the_sidebar_to_bring_it_back() {
    let mut app = app(80, 12);
    let id = app.shown().id();
    let pane = claude(&app);
    settle(&mut app, &[pane]);
    app.set_bare_modifiers(BareModifiers::NotReported("test"), Instant::now());
    command(&mut app, "x");
    assert!(app.current().is_none());
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, true));
    assert_eq!(app.sidebar.selected_row().unwrap().workspace, Some(id));
    app.notices = Default::default();
    let drawn = draw(&mut app, SCREEN);
    let all = screen_text(&drawn);
    assert!(all.contains("No session is shown"), "{all}");
    assert!(all.contains(" ◁"), "{all}");
    let hints = " COMMAND   q quit · X end · N new task · ⏎ open/fold · ";
    assert!(line(&drawn, 39).starts_with(hints), "{all}");
    command(&mut app, "i1");
    assert_eq!(notice(&app), NOTHING_TO_TYPE_INTO);
    app.notices = Default::default();

    // Its output redraws nothing once its row says what it is doing.
    until(&mut app, "it to be idle", |app| {
        row(app, id).status == Some(Status::Idle)
    });
    let key = app.frame_key();
    let seq = app.session(id).unwrap().term().output_seq();
    feed_hidden(&app, id);
    app.tick();
    assert_eq!(app.session(id).unwrap().term().output_seq(), seq);
    assert_eq!(app.frame_key(), key);

    command(&mut app, "x");
    assert!(notice(&app).contains("is hidden already"));
    assert_eq!(app.hidden.len(), 1);
    enter(&mut app);
    assert_eq!((app.shown().id(), app.sidebar_focused()), (id, false));
    draw(&mut app, SCREEN);
    assert_sizes(&app);
    assert!(contents(&app, id).contains("unseen"));
    typed(&mut app, "again");
    wait_for(&mut app, pane, "again");
    finish(app);
}

/// Its Claude isn't there to be seen, so its file is shown as for a task that isn't open.
#[test]
fn a_hidden_task_is_previewed() {
    let mut app = app(80, 12);
    app.shown_mut().set_task("ida");
    app.sidebar
        .set_projects(vec![project("one", &[("alpha", "ida")])]);
    app.refresh_sidebar();
    let id = app.shown().id();
    select(&mut app, id);
    assert!(app.preview().is_none());
    // The last one, and then one beside another.
    for left in [0, 1] {
        press(&mut app, 'x', KeyModifiers::NONE);
        assert_eq!((app.workspaces.len(), app.hidden.len()), (left, 1));
        assert!(
            app.preview()
                .is_some_and(|(_, t)| t.doc.id.as_deref() == Some("ida"))
        );
        let all = screen_text(&draw(&mut app, SCREEN));
        assert!(all.contains(" preview ") && all.contains("alpha"), "{all}");
        assert!(!all.contains("No session is shown"), "{all}");
        enter(&mut app);
        assert_eq!(app.shown().id(), id);
        assert!(app.preview().is_none() && app.hidden.is_empty());
        if left == 0 {
            open(&mut app);
            select(&mut app, id);
            assert!(app.preview().is_none(), "in the background, not hidden");
        }
    }
    // An agent without a task has no file.
    let other = app.workspaces[0].id();
    select(&mut app, other);
    press(&mut app, 'x', KeyModifiers::NONE);
    assert!(app.preview().is_none() && app.hidden.len() == 1);
    finish(app);
}

/// Text on the screen of `id`, without its program having to write it.
fn feed_hidden(app: &App, id: WorkspaceId) {
    let term = app.session(id).unwrap().term();
    term.parser().process(b"unseen");
}

#[test]
fn a_hidden_session_can_be_ended_and_quitting_ends_it() {
    let mut app = app(80, 12);
    let (ended, quit) = (Tree::new(), Tree::new());
    let first = app.shown().id();
    tree_pane(&mut app, &ended);
    let second = open(&mut app);
    tree_pane(&mut app, &quit);
    let third = open(&mut app);
    for id in [first, second] {
        select(&mut app, id);
        press(&mut app, 'x', KeyModifiers::NONE);
        assert!(app.sidebar_focused(), "the focus stays");
        assert_eq!(app.shown().id(), third);
    }
    assert_eq!((app.workspaces.len(), app.hidden.len()), (1, 2));
    assert!(ended.running("program") && quit.running("child"));

    select(&mut app, first);
    end_at(&mut app, Instant::now());
    let warning = notice(&app);
    assert!(warning.contains("Claude and 1 pane beside it"), "{warning}");
    assert_eq!(app.hidden.len(), 2);
    end_at(&mut app, Instant::now() + REPEAT);
    assert!(app.session(first).is_none() && app.session(second).is_some());
    assert_eq!(app.shown().id(), third);
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    assert!(ended.ended("program") && ended.ended("child"));
    assert!(quit.running("program") && quit.running("child"));
    finish(app);
    assert!(quit.ended("program") && quit.ended("child"));
}

/// `/exit` is `X` without the question.
#[test]
fn a_claude_told_to_end_takes_its_session_along() {
    let mut app = app(80, 12);
    let tree = Tree::new();
    let first = app.shown().id();
    tree_pane(&mut app, &tree);
    let second = open(&mut app);
    let third = open(&mut app);
    let pane = claude(&app);
    settle(&mut app, &[pane]);
    let end = |app: &App, id| {
        let term = app.session(id).unwrap().term();
        term.write(shell::end_echoing_program());
    };

    // In the background, with a pane beside it. The typing isn't interrupted.
    app.mode = Mode::Insert;
    end(&app, first);
    until(&mut app, "its end", |app| app.session(first).is_none());
    assert_eq!((app.shown().id(), app.mode), (third, Mode::Insert));
    let said = notice(&app);
    assert!(
        said.ends_with("has ended, and with it 1 pane beside it"),
        "{said}"
    );
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    assert!(tree.ended("program") && tree.ended("child"));
    typed(&mut app, "goes-on");
    wait_for(&mut app, pane, "goes-on");
    enter(&mut app);

    // The one being typed into: what is still being typed goes nowhere, and does nothing.
    app.mode = Mode::Insert;
    end(&app, third);
    until(&mut app, "its end", |app| app.session(third).is_none());
    assert_eq!((app.shown().id(), app.mode), (second, Mode::Command));
    let t = app.typing_cut_off.unwrap();
    let ms = |n| t + Duration::from_millis(n);
    for (n, c) in "quXxi".chars().enumerate() {
        key_at(&mut app, KeyCode::Char(c), ms(300 * (n as u64 + 1)));
    }
    assert!(!app.should_quit() && app.confirm_end.is_none());
    assert_eq!((app.workspaces.len(), app.mode), (1, Mode::Command));
    assert!(!contents(&app, second).contains("qu"));
    key_at(&mut app, KeyCode::Char('i'), ms(2000));
    assert_eq!(app.mode, Mode::Insert, "a pause, and keys count again");
    assert!(app.typing_cut_off.is_none(), "also held ones");

    // The last one, hidden.
    app.mode = Mode::Command;
    app.hide_session(second, ms(3000));
    end(&app, second);
    until(&mut app, "its end", |app| app.session(second).is_none());
    assert!(app.workspaces.is_empty() && app.hidden.is_empty());
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, true));
    finish(app);
}

/// Neither the form nor the viewer closes, even if it was the last session or the one behind them.
#[test]
fn a_claude_that_ends_leaves_the_form_and_the_viewer_open() {
    let mut app = app(80, 12);
    app.sidebar
        .set_projects(vec![project("one", &[("alpha", "ida")])]);
    open(&mut app);
    for left in [1, 0] {
        command(&mut app, "hgj");
        command(&mut app, if left == 1 { "v" } else { "N" });
        let id = app.shown().id();
        let term = app.shown().term();
        // Once it reads, on macOS.
        term.write(shell::end_echoing_program());
        until(&mut app, "its end", |app| app.session(id).is_none());
        assert_eq!(app.workspaces.len(), left);
        assert_eq!(app.viewer().is_some(), left == 1);
        assert_eq!(app.form().is_some(), left == 0);
        assert!(app.typing_cut_off.is_none());
        draw(&mut app, SCREEN);
        if left == 1 {
            assert!(!app.sidebar_focused());
            command(&mut app, "v");
            assert!(app.viewer().is_none() && app.sidebar_focused());
        }
    }
    app.form = None;
    // And the viewer over nothing.
    let last = open(&mut app);
    command(&mut app, "hgjv");
    app.shown().term().write(shell::end_echoing_program());
    until(&mut app, "its end", |app| app.session(last).is_none());
    assert!(app.viewer().is_some() && !app.sidebar_focused());
    draw(&mut app, SCREEN);
    command(&mut app, "v");
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, true));
    finish(app);
}

/// The warning was about a session that has gone: the next `X` is for another.
#[test]
fn a_warning_goes_with_the_session_it_was_for() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    open(&mut app);
    app.mode = Mode::Command;
    let t = Instant::now();
    end_at(&mut app, t);
    app.shown().term().write(shell::end_echoing_program());
    until(&mut app, "its end", |app| app.workspaces.len() == 1);
    end_at(&mut app, t + REPEAT);
    assert_eq!(app.shown().id(), first);
    finish(app);
}

/// An agent without a task can't be started again, so there is nothing to keep once it has exited.
#[test]
fn an_exited_agent_without_a_task_is_closed_and_not_hidden() {
    let mut app = app(80, 12);
    let id = app.shown().id();
    let pane = claude(&app);
    let shell = shell_pane(&mut app, "shell");
    draw(&mut app, SCREEN);
    settle(&mut app, &[pane, shell]);
    command(&mut app, "kx");
    assert!(app.current().is_none());
    // It ends while hidden, and the pane beside it after that.
    let end = |app: &App, at: usize| {
        let pane = &app.session(id).unwrap().panes()[at];
        pane.term().unwrap().write(shell::fail_echoing_program());
    };
    end(&app, 0);
    until(&mut app, "its exit", |app| {
        row(app, id).status == Some(Status::Exited)
    });
    end(&app, 1);
    until(&mut app, "the pane to close", |app| {
        app.session(id).unwrap().pane_count() == 1 && app.closing.is_empty()
    });
    assert!(row(&app, id).hidden, "it stays listed");
    enter(&mut app);
    assert_eq!(app.shown().id(), id, "what it left is there to read");
    assert_eq!(app.shown().term().status(), Status::Exited);
    command(&mut app, "x");
    assert!(app.session(id).is_none());
    finish(app);
}

/// A held key hides one session, and closes nothing in the one shown next.
#[test]
fn a_held_x_stops_at_one_session() {
    for key in ['x', 'X'] {
        let mut app = app(80, 12);
        let shell = shell_pane(&mut app, "shell");
        open(&mut app);
        app.mode = Mode::Command;
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let code = KeyCode::Char(key);
        if key == 'X' {
            end_at(&mut app, t0);
        }
        key_at(&mut app, code, ms(500));
        for n in 1..40 {
            key_at(&mut app, code, ms(500 + n * 50));
        }
        assert_eq!((app.workspaces.len(), app.shown().pane_count()), (1, 2));
        assert_eq!(app.hidden.len(), usize::from(key == 'x'));
        // Once let go it counts again.
        key_at(&mut app, code, ms(3000));
        assert!(app.shown().pane(shell).is_none());
        finish(app);
    }
}

#[test]
fn a_drag_in_the_session_being_hidden_ends() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    let second = open(&mut app);
    let pane = claude(&app);
    settle(&mut app, &[pane]);
    for forwarded in [false, true] {
        feed(&app, pane, b"\x1b[2J\x1b[Hsome text");
        if forwarded {
            feed(&app, pane, b"\x1b[?1002h\x1b[?1006h");
        }
        mouse(&mut app, MouseEventKind::Down(LEFT), 1, 1);
        mouse(&mut app, MouseEventKind::Drag(LEFT), 5, 1);
        assert_eq!(app.shown().forwarding(), forwarded);
        command(&mut app, "x");
        assert_eq!(app.shown().id(), first);
        let hidden = app.session(second).unwrap();
        assert!(hidden.selection().is_none() && !hidden.forwarding());
        mouse(&mut app, MouseEventKind::Drag(LEFT), 9, 5);
        mouse(&mut app, MouseEventKind::Up(LEFT), 9, 5);
        assert!(app.shown().selection().is_none());
        assert!(app.take_terminal_output().is_empty(), "nothing copied");
        select(&mut app, second);
        enter(&mut app);
        assert_eq!(app.shown().id(), second);
        draw(&mut app, SCREEN);
    }
    finish(app);
}

/// The keys are the viewer's while it is open.
#[test]
fn neither_key_reaches_a_session_under_the_viewer() {
    let mut app = app(80, 12);
    app.sidebar
        .set_projects(vec![project("one", &[("alpha", "ida")])]);
    command(&mut app, "hgjv");
    assert!(app.viewer().is_some());
    command(&mut app, "xX");
    end_twice(&mut app);
    assert!(app.viewer().is_some() && app.hidden.is_empty());
    assert_eq!(app.workspaces.len(), 1);
    finish(app);
}
