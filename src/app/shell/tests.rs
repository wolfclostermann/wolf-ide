//! `!`, and what is particular to shells in hiding, with the program that echoes what is typed as the
//! configured shell. `cat` says nothing before something is typed.

use std::path::Path;
use std::time::Duration;

use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::layout::Rect;

use super::super::closing::tests::{
    add_agent, end_at, enter, key_at, notice, open, screen_text, select, tree_pane, until,
};
use super::super::pane::tests::{
    LEFT, SCREEN, app, assert_sizes, claude, command, draw, finish, focused, line, mouse, press,
    settle, shell_pane, term, text, typed, wait_for,
};
use super::super::{Mode, Pane};
use super::*;
use crate::keys::REPEAT;
use crate::platform::shell;
use crate::sidebar::Kind;
use crate::sidebar::tests::project;
use crate::term::Status;
use crate::term::tree_tests::Tree;
use crate::tiling::PaneId;

/// What the stand-in is called.
const NAME: &str = if cfg!(windows) { "cmd" } else { "cat" };

fn hidden_pane(app: &App, id: PaneId) -> &Pane {
    let mut all = app.sessions().flat_map(Workspace::hidden_panes);
    all.find(|p| p.id() == id).expect("it is hidden")
}

fn write_hidden(app: &App, id: PaneId, bytes: &[u8]) {
    hidden_pane(app, id).term().unwrap().write(bytes.to_vec());
}

/// The kinds and names of the rows under `Agents` or a project, with the selected one in brackets.
fn rows(app: &App) -> Vec<String> {
    let rows = app.sidebar.rows().iter().enumerate();
    let text = |(i, r): (usize, &crate::sidebar::Row)| {
        let indent = if r.kind == Kind::Pane { "- " } else { "" };
        let text = format!("{indent}{}", r.title);
        if app.sidebar.selected() == Some(i) {
            format!("[{text}]")
        } else {
            text
        }
    };
    rows.map(text).collect()
}

/// Select the row of hidden pane `id`, in COMMAND.
fn select_pane(app: &mut App, id: PaneId) {
    app.mode = Mode::Command;
    app.focus_sidebar();
    press(app, 'g', KeyModifiers::NONE);
    let mut rows = app.sidebar.rows().iter();
    let at = rows.position(|r| r.pane == Some(id)).expect("a row");
    app.sidebar.select(at);
}

fn named(app: &mut App, tasks: &[(&str, &str)]) -> String {
    app.sidebar.set_projects(vec![project("one", tasks)]);
    app.refresh_sidebar();
    app.shown().name().to_string()
}

#[test]
fn a_shell_opens_in_the_folder_of_the_focused_pane_and_is_typed_into() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    let folder = std::env::current_dir().unwrap().join("src");
    let areas = app.areas;
    let notes = app
        .shown_mut()
        .open_pane("notes", &folder, &areas, |_| Ok(Content::Text("")))
        .unwrap();
    command(&mut app, "!");
    let in_folder = focused(&app);
    assert_eq!(app.shown().panes()[2].id(), in_folder);
    assert_eq!(app.mode, Mode::Insert);
    assert_eq!(app.shown().pane(in_folder).unwrap().folder(), folder);
    assert_eq!(term(&app, in_folder).resized().0, 0, "its size at once");
    typed(&mut app, "typed-in");
    wait_for(&mut app, in_folder, "typed-in");
    assert!(!text(&app, claude).contains("typed-in"));

    // With Shift, as some terminals report it; and from Claude's, in its own folder.
    app.shown_mut().focus_pane(claude);
    app.mode = Mode::Command;
    press(&mut app, '!', KeyModifiers::SHIFT);
    let second = app.shown().focused_pane();
    assert_eq!(second.folder(), app.shown().folder());
    assert_ne!(second.folder(), folder);
    // They can be told apart.
    let names = app.shown().panes().iter().map(Pane::name);
    let names: Vec<&str> = names.collect();
    let second = format!("{NAME} 2");
    assert_eq!(names, ["orchestrator", "notes", NAME, &second]);
    let last = app.shown().folder().file_name().unwrap().to_string_lossy();
    let title = format!(" {second} · {last} ");
    let drawn = screen_text(&draw(&mut app, SCREEN));
    assert!(drawn.contains(&title), "{drawn}");

    // A number that is free again is used again.
    app.shown_mut().focus_pane(in_folder);
    command(&mut app, "X!");
    assert_eq!(app.shown().focused_pane().name(), NAME);
    assert!(app.shown().pane(notes).is_some());

    // Ctrl-a does as in Claude's pane: to COMMAND, and there it goes through.
    press(&mut app, 'a', KeyModifiers::CONTROL);
    assert_eq!(app.mode, Mode::Command);
    press(&mut app, 'a', KeyModifiers::CONTROL);
    assert_eq!(app.mode, Mode::Insert);
    finish(app);
}

/// It really is started there.
#[test]
fn the_shell_runs_in_that_folder() {
    let mut app = app(80, 12);
    app.config.shell = shell::command_line(if cfg!(windows) {
        "cd & pause"
    } else {
        "pwd; cat"
    });
    let folder = std::env::current_dir().unwrap().join("src").join("app");
    let areas = app.areas;
    app.shown_mut()
        .open_pane("notes", &folder, &areas, |_| Ok(Content::Text("")))
        .unwrap();
    command(&mut app, "!");
    let pane = focused(&app);
    let end: std::path::PathBuf = ["src", "app"].iter().collect();
    wait_for(&mut app, pane, end.to_str().unwrap());
    finish(app);
}

#[test]
fn from_a_subagent_it_opens_in_the_folder_of_the_session() {
    let mut app = app(80, 12);
    let areas = app.areas;
    let elsewhere = Path::new("nowhere at all");
    app.shown_mut()
        .open_pane("notes", elsewhere, &areas, |_| Ok(Content::Text("")))
        .unwrap();
    add_agent(&mut app);
    command(&mut app, "s!");
    assert_eq!(app.mode, Mode::Insert);
    assert!(!app.in_column());
    assert_eq!(app.shown().focused_pane().folder(), app.shown().folder());
    finish(app);
}

#[test]
fn from_the_sidebar_it_opens_in_the_session_selected() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    app.shown_mut().set_task("ida");
    let second = open(&mut app);
    let third = open(&mut app);
    named(&mut app, &[("alpha", "ida"), ("beta", "idb")]);
    // In the background, then hidden.
    for id in [first, second] {
        select(&mut app, id);
        if id == second {
            press(&mut app, 'x', KeyModifiers::NONE);
            assert_eq!(app.hidden.len(), 1);
        }
        press(&mut app, '!', KeyModifiers::NONE);
        assert_eq!((app.shown().id(), app.shown().pane_count()), (id, 2));
        assert_eq!((app.mode, app.sidebar_focused()), (Mode::Insert, false));
        assert!(app.hidden.is_empty());
        draw(&mut app, SCREEN);
        assert_sizes(&app);
        typed(&mut app, "typed-in");
        let pane = focused(&app);
        wait_for(&mut app, pane, "typed-in");
    }
    assert_eq!(app.session(third).unwrap().pane_count(), 1);

    // On the row of a hidden pane, in its session.
    command(&mut app, "x");
    let pane = app.shown().hidden_panes()[0].id();
    app.show(0);
    select_pane(&mut app, pane);
    press(&mut app, '!', KeyModifiers::NONE);
    assert_eq!((app.shown().id(), app.shown().pane_count()), (second, 2));
    assert_eq!(app.shown().hidden_panes().len(), 1);
    assert_eq!(app.shown().focused_pane().name(), format!("{NAME} 2"));
    finish(app);
}

#[test]
fn without_an_open_session_it_only_says_so() {
    let mut app = app(80, 12);
    named(&mut app, &[("alpha", "ida")]);
    command(&mut app, "hg!");
    assert_eq!(notice(&app), NO_SESSION);
    command(&mut app, "j!");
    assert_eq!(notice(&app), "\u{201c}alpha\u{201d} isn't open");
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, true));
    // Under the viewer it is one of the keys that do nothing.
    command(&mut app, "v!");
    assert!(app.viewer().is_some() && app.mode == Mode::Command);
    assert_eq!(app.shown().pane_count(), 1);
    command(&mut app, "v");

    let id = app.shown().id();
    app.close_workspace(id);
    command(&mut app, "g!");
    assert_eq!(notice(&app), NO_SESSION);
    assert!(app.current().is_none() && app.mode == Mode::Command);
    finish(app);
}

#[test]
fn a_shell_that_cannot_be_started_changes_nothing() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    open(&mut app);
    select(&mut app, first);
    app.config.shell = vec!["no-such-shell".into()];
    let seq = app.session(first).unwrap().view_seq();
    press(&mut app, '!', KeyModifiers::NONE);
    let said = notice(&app);
    assert!(said.starts_with("Can't open a shell: "), "{said}");
    assert!(said.contains("no-such-shell"), "{said}");
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Command, true));
    assert_ne!(app.shown().id(), first);
    let session = app.session(first).unwrap();
    assert_eq!((session.pane_count(), session.view_seq()), (1, seq));

    // Nor one in a folder that is gone.
    app.config.shell = shell::echoing_program();
    let areas = app.areas;
    app.shown_mut()
        .open_pane("notes", Path::new("gone"), &areas, |_| {
            Ok(Content::Text(""))
        })
        .unwrap();
    command(&mut app, "l!");
    assert!(notice(&app).ends_with("gone is not a folder"));
    assert_eq!(app.shown().pane_count(), 2);
    finish(app);
}

/// What it wrote goes with its pane, so that is said. One that ends well says nothing.
#[test]
fn a_shell_that_fails_at_once_says_so() {
    let mut app = app(80, 12);
    let fails = if cfg!(windows) {
        "echo bad option& exit 3"
    } else {
        "echo bad option; exit 3"
    };
    for (line, code) in [(fails, Some(3)), ("exit 0", None)] {
        app.notices = Default::default();
        app.config.shell = shell::command_line(line);
        command(&mut app, "!");
        until(&mut app, "its end", |app| app.shown().pane_count() == 1);
        let said = notice(&app);
        match code {
            Some(code) => {
                let expected = format!("ended as soon as it started, with code {code}");
                assert!(said.contains(&expected), "{said}");
            }
            None => assert_eq!(said, ""),
        }
    }
    finish(app);
}

#[test]
fn x_hides_a_shell_and_enter_brings_the_same_one_back() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    command(&mut app, "!");
    let shell = focused(&app);
    command(&mut app, "!");
    let other = focused(&app);
    settle(&mut app, &[claude, shell, other]);
    app.shown_mut().focus_pane(shell);
    command(&mut app, "zx");
    let said = notice(&app);
    assert!(said.contains("is hidden and runs on"), "{said}");
    assert!(app.closing.is_empty());
    assert_eq!(
        (focused(&app), app.mode),
        (other, Mode::Command),
        "the one before"
    );
    assert!(!app.shown().zoomed());
    let tiles = app.shown().tiles(&app.areas);
    assert_eq!(tiles.len(), 2);
    assert!(tiles.iter().all(|t| t.open), "the others have the room");
    assert_sizes(&app);

    // It reads on without redrawing or touching the clipboard, and keeps its size.
    let larger = Rect::new(0, 0, 130, 50);
    draw(&mut app, larger);
    until(&mut app, "all to be idle", |app| {
        let panes = app.shown().panes().iter().chain(app.shown().hidden_panes());
        let mut terms = panes.filter_map(Pane::term);
        terms.all(|t| t.status() == Status::Idle)
    });
    app.notices = Default::default();
    let key = app.frame_key();
    let size = hidden_pane(&app, shell).term().unwrap().resized();
    {
        let mut parser = hidden_pane(&app, shell).term().unwrap().parser();
        parser.process(b"\x1b]52;c;aGk=\x07");
    }
    app.tick();
    assert_eq!(app.frame_key(), key);
    write_hidden(&app, shell, b"while-hidden\r");
    until(&mut app, "its output", |app| {
        let term = hidden_pane(app, shell).term().unwrap();
        term.parser().screen().contents().contains("while-hidden")
    });
    assert_eq!(hidden_pane(&app, shell).term().unwrap().resized(), size);

    select_pane(&mut app, shell);
    press(&mut app, 'x', KeyModifiers::NONE);
    assert!(notice(&app).contains("is hidden already"));
    enter(&mut app);
    assert_eq!((focused(&app), app.mode), (shell, Mode::Command));
    assert!(!app.sidebar_focused() && app.shown().hidden_panes().is_empty());
    let order: Vec<PaneId> = app.shown().panes().iter().map(Pane::id).collect();
    assert_eq!(order, [claude, shell, other], "where it was");
    draw(&mut app, larger);
    assert_sizes(&app);
    assert!(app.take_terminal_output().is_empty(), "nothing copied");
    wait_for(&mut app, shell, "while-hidden");
    typed(&mut app, "goes-on");
    wait_for(&mut app, shell, "goes-on");
    finish(app);
}

/// Neither goes on to the pane that gets the focus.
#[test]
fn a_held_x_hides_one_pane() {
    let mut app = app(80, 12);
    let claude = claude(&app);
    for name in ["a", "b"] {
        shell_pane(&mut app, name);
    }
    app.mode = Mode::Command;
    let t0 = Instant::now();
    for n in 0..40 {
        key_at(
            &mut app,
            KeyCode::Char('x'),
            t0 + Duration::from_millis(n * 50),
        );
    }
    let count = |app: &App| (app.shown().pane_count(), app.shown().hidden_panes().len());
    assert_eq!(count(&app), (2, 1));
    key_at(&mut app, KeyCode::Char('x'), t0 + Duration::from_secs(10));
    assert_eq!((count(&app), focused(&app)), ((1, 2), claude));
    key_at(&mut app, KeyCode::Char('x'), t0 + Duration::from_secs(20));
    assert!(app.current().is_none(), "Claude's pane: the session");
    finish(app);
}

#[test]
fn hidden_shells_have_rows_under_their_session() {
    let mut app = app(80, 12);
    app.shown_mut().set_task("ida");
    let agent = {
        open(&mut app);
        command(&mut app, "!");
        command(&mut app, "x");
        app.shown().hidden_panes()[0].id()
    };
    let name = named(&mut app, &[("alpha", "ida"), ("beta", "idb")]);
    app.show(0);
    let mut of_task = Vec::new();
    for _ in 0..2 {
        command(&mut app, "!");
        of_task.push(focused(&app));
    }
    command(&mut app, "x");
    command(&mut app, "gx");
    let (two, pane) = (format!("- {NAME} 2"), format!("- {NAME}"));
    let all = ["one", "alpha", &two, &pane, "beta", "Agents", &name, &pane];
    assert_eq!(rows(&app), all);

    // The screen shows their marks, and a click finds them.
    command(&mut app, "h");
    draw(&mut app, SCREEN);
    let drawn = draw(&mut app, SCREEN);
    let row = line(&drawn, 3);
    assert!(row.contains(&format!("{NAME} 2 ◁")), "{row}");
    mouse(&mut app, MouseEventKind::Down(LEFT), 8, 4);
    mouse(&mut app, MouseEventKind::Up(LEFT), 8, 4);
    let selected = app.sidebar.selected_row().unwrap().pane;
    assert_eq!(selected, Some(of_task[0]));
    app.notices = Default::default();
    let hints = line(&draw(&mut app, Rect::new(0, 0, 80, 40)), 39);
    let expected =
        " COMMAND   q quit · ⏎ bring back · X close · ! shell · N new · v read · j/k move";
    assert!(hints.starts_with(expected), "{hints}");

    // It is previewed and read as its task is.
    assert!(app.preview().is_none(), "that is open");
    let task = app.shown().id();
    app.hide_session(task, Instant::now());
    select_pane(&mut app, of_task[0]);
    assert_eq!(app.preview().unwrap().1.slug, "alpha");
    press(&mut app, 'v', KeyModifiers::NONE);
    assert!(app.viewer().is_some());
    press(&mut app, 'v', KeyModifiers::NONE);

    // Folded away with the task; its session too then.
    command(&mut app, "g");
    enter(&mut app);
    assert_eq!(rows(&app), ["[one]", "Agents", &name, &pane]);
    enter(&mut app);

    // It brings the hidden session along, in which the other stays hidden.
    select_pane(&mut app, of_task[0]);
    enter(&mut app);
    assert_eq!((app.shown().id(), focused(&app)), (task, of_task[0]));
    assert!(app.hidden.is_empty());
    assert_eq!(app.shown().hidden_panes()[0].id(), of_task[1]);
    // The selection went to the session's row.
    let all = ["one", "[alpha]", &two, "beta", "Agents", &name, &pane];
    assert_eq!(rows(&app), all);
    assert!(app.preview().is_none());

    // Without a task there is nothing to read.
    select_pane(&mut app, agent);
    assert!(app.preview().is_none());
    press(&mut app, 'v', KeyModifiers::NONE);
    assert!(app.viewer().is_none());
    finish(app);
}

#[test]
fn a_hidden_shell_that_ends_loses_its_row() {
    let mut app = app(80, 12);
    let name = named(&mut app, &[]);
    let claude = claude(&app);
    for _ in 0..2 {
        command(&mut app, "!");
    }
    let shells: Vec<PaneId> = app.shown().panes()[1..].iter().map(Pane::id).collect();
    settle(&mut app, &shells);
    command(&mut app, "x");
    command(&mut app, "gx");
    let (two, first) = (format!("- {NAME} 2"), format!("- {NAME}"));
    assert_eq!(rows(&app), ["one", "Agents", &name, &two, &first]);
    select_pane(&mut app, shells[1]);
    write_hidden(&app, shells[1], &shell::end_echoing_program());
    until(&mut app, "its end", |app| {
        app.shown().hidden_panes().len() == 1 && app.closing.is_empty()
    });
    let agent = format!("[{name}]");
    assert_eq!(rows(&app), ["one", "Agents", &agent, &first]);
    assert!(app.sidebar_focused(), "nothing else moves");

    // `X` closes the other, without asking, and stays there; the next one is for the session.
    select_pane(&mut app, shells[0]);
    let now = Instant::now();
    end_at(&mut app, now);
    assert_eq!(rows(&app), ["one", "Agents", &agent]);
    assert!(app.shown().hidden_panes().is_empty() && app.sidebar_focused());
    end_at(&mut app, now + Duration::from_millis(50));
    assert!(app.confirm_end.is_none(), "still the same press");
    end_at(&mut app, now + 2 * REPEAT);
    assert!(app.confirm_end.is_some());
    assert_eq!(focused(&app), claude);
    finish(app);
}

/// Hiding the session and bringing it back leaves its panes as they were; ending it ends them all.
#[test]
fn hidden_panes_go_and_come_with_their_session() {
    let mut app = app(80, 12);
    let first = app.shown().id();
    let (ended, closed, quit) = (Tree::new(), Tree::new(), Tree::new());
    tree_pane(&mut app, &closed);
    command(&mut app, "x");
    let row = app.shown().hidden_panes()[0].id();
    tree_pane(&mut app, &ended);
    command(&mut app, "gx");
    shell_pane(&mut app, "visible");
    let counts = |app: &App| {
        let session = app.session(first).unwrap();
        (session.pane_count(), session.hidden_panes().len())
    };
    assert_eq!(counts(&app), (2, 2));
    app.hide_session(first, Instant::now());
    assert_eq!(counts(&app), (2, 2));
    select(&mut app, first);
    enter(&mut app);
    assert_eq!((app.shown().id(), counts(&app)), (first, (2, 2)));

    // `X` on its row, with what it started.
    select_pane(&mut app, row);
    end_at(&mut app, Instant::now());
    until(&mut app, "the reaper", |app| app.closing.is_empty());
    assert!(closed.ended("program") && closed.ended("child"));
    assert!(ended.running("program") && ended.running("child"));

    let second = open(&mut app);
    tree_pane(&mut app, &quit);
    command(&mut app, "x");
    select(&mut app, first);
    let now = Instant::now() + REPEAT;
    end_at(&mut app, now);
    let warning = app.notice(now).unwrap();
    let ends = "with Claude, 1 pane beside it and 1 hidden pane";
    assert!(warning.ends_with(ends), "{warning}");
    end_at(&mut app, now + REPEAT);
    assert!(app.session(first).is_none() && app.session(second).is_some());
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    assert!(ended.ended("program") && ended.ended("child"));
    assert!(quit.running("program") && quit.running("child"));
    finish(app);
    assert!(quit.ended("program") && quit.ended("child"));
}

/// As with `/exit`.
#[test]
fn a_claude_that_ends_takes_its_hidden_shells_along() {
    let mut app = app(80, 12);
    let pane = claude(&app);
    let tree = Tree::new();
    tree_pane(&mut app, &tree);
    command(&mut app, "x");
    settle(&mut app, &[pane]);
    app.notices = Default::default();
    term(&app, pane).write(shell::end_echoing_program());
    until(&mut app, "its end", |app| app.workspaces.is_empty());
    let said = notice(&app);
    assert!(said.ends_with("and with it 1 hidden pane"), "{said}");
    until(&mut app, "the reapers", |app| app.closing.is_empty());
    assert!(tree.ended("program") && tree.ended("child"));
    finish(app);
}

/// For the test not to end up in the user's history.
const KEEP_NO_HISTORY: &str = "Set-PSReadLineOption -HistorySaveStyle SaveNothing";

/// The shells of this machine, as a user has them: typing, `Ctrl-C`, the history, a new size, and the
/// key that ends them.
#[test]
#[ignore = "runs the real shells, which may be slow to start"]
fn real_shells_can_be_used() {
    shell::heed_ctrl_c();
    let shells: &[(&[&str], &str)] = if cfg!(windows) {
        &[
            (
                &["pwsh", "-NoExit", "-Command", KEEP_NO_HISTORY],
                "ping -n 60 127.0.0.1",
            ),
            (
                &["powershell", "-NoExit", "-Command", KEEP_NO_HISTORY],
                "ping -n 60 127.0.0.1",
            ),
            (&["cmd"], "ping -n 60 127.0.0.1"),
            (&[r"C:\Program Files\Git\bin\bash.exe", "-l"], "sleep 60"),
        ]
    } else {
        &[(&["zsh", "-l"], "sleep 60"), (&["bash", "-l"], "sleep 60")]
    };
    for (command_line, long) in shells {
        let mut app = app(80, 12);
        app.config.shell = command_line.iter().map(|s| s.to_string()).collect();
        command(&mut app, "!");
        let pane = focused(&app);
        let key = |app: &mut App, code, modifiers| {
            app.handle_event(Event::Key(KeyEvent::new(code, modifiers)));
        };
        let wait = |app: &mut App, what: &str, done: &dyn Fn(&str) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while !done(&text(app, pane)) {
                let screen = text(app, pane);
                assert!(
                    Instant::now() < deadline,
                    "{command_line:?} {what}: {screen}"
                );
                std::thread::sleep(Duration::from_millis(20));
                app.tick();
            }
        };
        let count = |text: &str, what: &str| text.matches(what).count();
        let unix = !command_line[0].starts_with('p') && command_line[0] != "cmd";
        if unix {
            typed(&mut app, "unset HISTFILE");
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        }
        // Typed once and printed once.
        typed(&mut app, "echo one-two");
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait(&mut app, "echo", &|t| count(t, "one-two") == 2);
        typed(&mut app, long);
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        std::thread::sleep(Duration::from_secs(2));
        key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
        std::thread::sleep(Duration::from_millis(500));
        typed(&mut app, "echo after");
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait(&mut app, "Ctrl-C", &|t| count(t, "after") == 2);
        for _ in 0..3 {
            key(&mut app, KeyCode::Up, KeyModifiers::NONE);
        }
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait(&mut app, "the history", &|t| {
            let since = t.rsplit("after").next().unwrap();
            count(since, "one-two") == 2
        });
        draw(&mut app, Rect::new(0, 0, 150, 50));
        assert_sizes(&app);
        typed(&mut app, "echo resized");
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        wait(&mut app, "a new size", &|t| count(t, "resized") == 2);
        println!("{}", line(&draw(&mut app, Rect::new(0, 0, 150, 50)), 24));
        println!("{}", line(&draw(&mut app, Rect::new(0, 0, 150, 50)), 25));
        if unix {
            key(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
        } else {
            typed(&mut app, "exit");
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        }
        until(&mut app, "its end", |app| app.shown().pane_count() == 1);
        assert_eq!(notice(&app), "");
        finish(app);
    }
}
