//! `e`, and what is particular to editors in hiding, closing and quitting, with real programs: as the
//! configured editor one that says which file it was given and then echoes what is typed.

use std::fs;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;

use super::super::Mode;
use super::super::closing::tests::{
    add_agent, end_at, enter, key_at, notice, open, screen_text, select, until, x_key,
};
use super::super::pane::tests::{
    SCREEN, app, assert_sizes, claude, command, draw, finish, focused, line, press, shell_pane,
    term, typed, wait_for,
};
use super::*;
use crate::input::BareModifiers;
use crate::keys::REPEAT;
use crate::notice::Notices;
use crate::platform::program;
use crate::sidebar::Kind;
use crate::sidebar::tests::project;
use crate::term::Status;
use crate::tracker::Project;

/// What the stand-in is called.
const NAME: &str = if cfg!(windows) { "cmd" } else { "sh" };

/// A project `one` with the tasks `alpha` (id `ida`) and `beta` (`idb`), in a temporary folder with a
/// space in its name.
struct Files(PathBuf);

impl Files {
    fn new() -> Files {
        let name = format!("wi test edit {}", uuid::Uuid::new_v4());
        let files = Files(std::env::temp_dir().join(name));
        for (file, title) in [
            (files.project_file(), "one"),
            (files.task("alpha"), "alpha"),
            (files.task("beta"), "beta"),
        ] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, format!("# {title}\n")).unwrap();
        }
        files
    }

    fn project_file(&self) -> PathBuf {
        self.0.join("PROJECT.md")
    }

    fn task(&self, name: &str) -> PathBuf {
        self.0.join(name).join("TASK.md")
    }

    fn listed(&self) -> Project {
        let mut project = project("one", &[("alpha", "ida"), ("beta", "idb")]);
        project.path = self.project_file();
        for task in &mut project.tasks {
            task.path = self.task(&task.slug);
        }
        project
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A session of task `alpha`, which the sidebar lists with `beta`.
fn setup() -> (Files, App) {
    let files = Files::new();
    let mut app = app(80, 12);
    app.config.editor = shell::stand_in_editor();
    app.shown_mut().set_task("ida");
    app.sidebar.set_projects(vec![files.listed()]);
    app.refresh_sidebar();
    (files, app)
}

/// The editor of `file` and its session.
fn editor_of(app: &App, file: &Path) -> Option<(WorkspaceId, PaneId)> {
    app.sessions()
        .find_map(|w| Some((w.id(), w.editor_of(file)?)))
}

fn editors(app: &App) -> usize {
    app.sessions().map(Workspace::running_editors).sum()
}

/// `e` went into the editor of `file`, which is shown in session `id` and typed into; it was given the
/// file.
fn assert_editing(app: &mut App, id: WorkspaceId, file: &Path) -> PaneId {
    let (session, pane) = editor_of(app, file).unwrap_or_else(|| panic!("{}", notice(app)));
    assert_eq!(
        (session, app.shown().id(), focused(app)),
        (id, id, pane),
        "{}",
        notice(app)
    );
    assert_eq!((app.mode, app.sidebar_focused()), (Mode::Insert, false));
    assert!(app.viewer().is_none());
    draw(app, SCREEN);
    // A viewer pane has no terminal.
    if app.shown().viewer_pane().is_none() {
        assert_sizes(app);
    }
    let wanted = file.to_str().unwrap();
    // Wrapped, as it is long.
    let shown = |app: &App| {
        let text = term(app, pane).parser().screen().contents();
        text.replace('\n', "")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shown(app).contains(wanted) {
        assert!(Instant::now() < deadline, "no {wanted:?}: {}", shown(app));
        std::thread::sleep(Duration::from_millis(10));
    }
    pane
}

/// Put the selection on the row of task `id`, in COMMAND.
fn select_task(app: &mut App, id: &str) {
    app.mode = Mode::Command;
    app.focus_sidebar();
    app.sidebar.select_task(id);
}

fn select_row(app: &mut App, is: impl Fn(&crate::sidebar::Row) -> bool) {
    app.mode = Mode::Command;
    app.focus_sidebar();
    let at = app.sidebar.rows().iter().position(is).expect("a row");
    app.sidebar.select(at);
}

/// `e` in the sidebar, which stays focused.
fn e(app: &mut App) {
    press(app, 'e', KeyModifiers::NONE);
    app.held.let_go();
}

#[test]
fn from_claude_a_shell_or_a_subagent_it_edits_the_task_of_the_session() {
    let (files, mut app) = setup();
    let first = app.shown().id();
    let claude = claude(&app);
    command(&mut app, "e");
    let file = files.task("alpha");
    let editor = assert_editing(&mut app, first, &file);
    assert_eq!(app.shown().pane_count(), 2);
    assert_eq!(
        app.shown().pane(editor).unwrap().folder(),
        file.parent().unwrap()
    );
    let title = format!(" {NAME} TASK.md · alpha · ");
    let drawn = screen_text(&draw(&mut app, SCREEN));
    assert!(drawn.contains(&title), "{drawn}");
    typed(&mut app, "typed-in");
    wait_for(&mut app, editor, "typed-in");

    // A shell from it starts in the file's folder; from that, and from a subagent, the same file.
    command(&mut app, "!");
    let shell = focused(&app);
    assert_eq!(
        app.shown().pane(shell).unwrap().folder(),
        file.parent().unwrap()
    );
    command(&mut app, "e");
    assert_eq!(assert_editing(&mut app, first, &file), editor);
    app.shown_mut().focus_pane(claude);
    add_agent(&mut app);
    command(&mut app, "se");
    assert_eq!(assert_editing(&mut app, first, &file), editor);
    assert!(!app.in_column());
    assert_eq!(app.shown().pane_count(), 3, "no second editor");
    finish(app);
}

#[test]
fn in_the_sidebar_it_edits_the_selected_task_or_project() {
    let (files, mut app) = setup();
    let first = app.shown().id();
    let second = open(&mut app);
    // A task that isn't open, and a project: in the session shown.
    select_task(&mut app, "idb");
    e(&mut app);
    assert_editing(&mut app, second, &files.task("beta"));
    let drawn = screen_text(&draw(&mut app, SCREEN));
    let title = format!(" {NAME} TASK.md · beta · ");
    assert!(drawn.contains(&title), "{drawn}");
    select_row(&mut app, |r| matches!(r.kind, Kind::Project { .. }));
    e(&mut app);
    let project = assert_editing(&mut app, second, &files.project_file());
    assert_eq!(app.shown().pane(project).unwrap().folder(), files.0);

    // An open task: in its own session, which is shown.
    select_task(&mut app, "ida");
    e(&mut app);
    let alpha = assert_editing(&mut app, first, &files.task("alpha"));
    finish(app);
    assert_ne!(alpha, project);
}

#[test]
fn in_the_sidebar_a_hidden_session_is_brought_back_and_a_hidden_pane_stands_for_its_task() {
    let (files, mut app) = setup();
    let first = app.shown().id();
    open(&mut app);
    select(&mut app, first);
    press(&mut app, 'x', KeyModifiers::NONE);
    assert_eq!(app.hidden_count(), 1);
    select_task(&mut app, "ida");
    e(&mut app);
    assert_editing(&mut app, first, &files.task("alpha"));
    assert_eq!(app.hidden_count(), 0);

    // The row of a shell of alpha, hidden.
    let (_, editor) = editor_of(&app, &files.task("alpha")).unwrap();
    app.mode = Mode::Command;
    let now = Instant::now();
    end_at(&mut app, now);
    app.held.let_go();
    end_at(&mut app, now + REPEAT);
    assert!(app.shown().pane(editor).is_none(), "{}", notice(&app));
    app.held.let_go();
    // Any other key, for the next `X` or `x` to count.
    press(&mut app, '?', KeyModifiers::NONE);
    app.shown_mut().focus_orchestrator();
    command(&mut app, "!");
    let shell = focused(&app);
    command(&mut app, "x");
    select_row(&mut app, |r| r.pane == Some(shell));
    e(&mut app);
    assert_editing(&mut app, first, &files.task("alpha"));
    finish(app);
}

#[test]
fn without_a_file_or_a_session_it_says_so() {
    let (_files, mut app) = setup();
    let alpha = app.shown().id();
    let agent = open(&mut app);
    // An agent without a task, from its pane and from its row.
    command(&mut app, "e");
    assert!(notice(&app).contains("this agent has no task"));
    select(&mut app, agent);
    e(&mut app);
    assert!(notice(&app).contains("this agent has no task"));
    assert_eq!(app.shown().pane_count(), 1);

    // No session shown, for a task that isn't open.
    for id in [alpha, agent] {
        select(&mut app, id);
        press(&mut app, 'x', KeyModifiers::NONE);
        app.held.let_go();
        press(&mut app, '?', KeyModifiers::NONE);
    }
    assert!(app.current().is_none());
    select_task(&mut app, "idb");
    e(&mut app);
    assert!(notice(&app).contains("open a task or an agent first"));
    assert_eq!(editors(&app), 0);
    finish(app);
}

#[test]
fn in_a_viewer_it_edits_the_file_shown_or_selected() {
    let (files, mut app) = setup();
    let first = app.shown().id();
    let notes = files.task("beta").with_file_name("my notes.md");
    fs::write(&notes, "# notes\n").unwrap();

    // Over the main area, on the list, which has TASK.md first.
    select_task(&mut app, "idb");
    e(&mut app);
    assert_editing(&mut app, first, &files.task("beta"));
    select_task(&mut app, "idb");
    press(&mut app, 'v', KeyModifiers::NONE);
    app.held.let_go();
    press(&mut app, 'j', KeyModifiers::NONE);
    assert!(app.viewer().is_some());
    e(&mut app);
    assert_editing(&mut app, first, &notes);
    // On a file.
    select_task(&mut app, "ida");
    press(&mut app, 'v', KeyModifiers::NONE);
    app.held.let_go();
    e(&mut app);
    let alpha = assert_editing(&mut app, first, &files.task("alpha"));

    // In a pane, which stays, so that the change is seen.
    command(&mut app, "X");
    assert!(notice(&app).contains("or holding it"), "the editor asks");
    assert!(app.shown().pane(alpha).is_some());
    app.shown_mut().focus_orchestrator();
    command(&mut app, "v");
    let viewer = focused(&app);
    assert!(app.shown().viewer_focused());
    command(&mut app, "e");
    assert_eq!(assert_editing(&mut app, first, &files.task("alpha")), alpha);
    assert!(app.shown().pane(viewer).is_some());
    finish(app);
}

#[test]
fn a_file_has_one_editor_from_e_wherever_that_is() {
    let (files, mut app) = setup();
    let first = app.shown().id();
    let file = files.project_file();
    let e_on_project = |app: &mut App| {
        select_row(app, |r| matches!(r.kind, Kind::Project { .. }));
        e(app);
    };
    e_on_project(&mut app);
    let editor = assert_editing(&mut app, first, &file);

    // Hidden.
    command(&mut app, "x");
    assert_eq!(app.shown().hidden_panes().len(), 1);
    press(&mut app, '?', KeyModifiers::NONE);
    e_on_project(&mut app);
    assert_eq!(assert_editing(&mut app, first, &file), editor);

    // In another session, shown or hidden.
    let second = open(&mut app);
    e_on_project(&mut app);
    assert_eq!(assert_editing(&mut app, first, &file), editor);
    select(&mut app, second);
    enter(&mut app);
    select(&mut app, first);
    press(&mut app, 'x', KeyModifiers::NONE);
    app.held.let_go();
    press(&mut app, '?', KeyModifiers::NONE);
    assert_eq!(app.hidden_count(), 1);
    e_on_project(&mut app);
    assert_eq!(assert_editing(&mut app, first, &file), editor);
    assert_eq!((editors(&app), app.hidden_count()), (1, 0));
    finish(app);
}

#[test]
fn a_program_or_file_that_is_missing_opens_nothing() {
    let (files, mut app) = setup();
    app.config.editor = vec!["no-such-editor".into()];
    let seq = app.shown().view_seq();
    select_task(&mut app, "ida");
    press(&mut app, 'v', KeyModifiers::NONE);
    app.held.let_go();
    e(&mut app);
    let text = notice(&app);
    assert!(
        text.contains("no program no-such-editor (the editor in config.toml)"),
        "{text}"
    );
    assert!(app.viewer().is_some(), "the file is still being read");
    assert_eq!((app.shown().pane_count(), app.shown().view_seq()), (1, seq));
    assert_eq!(app.mode, Mode::Command);

    app.config.editor = shell::stand_in_editor();
    fs::remove_file(files.task("alpha")).unwrap();
    e(&mut app);
    assert!(notice(&app).contains("There is no file to edit at"));
    assert_eq!(app.shown().pane_count(), 1);
    finish(app);
}

#[test]
fn an_editor_that_fails_at_once_says_so() {
    let (_files, mut app) = setup();
    app.config.editor = if cfg!(windows) {
        ["cmd.exe", "/d", "/c", "exit", "3"]
            .map(String::from)
            .to_vec()
    } else {
        ["/bin/sh", "-c", "exit 3"].map(String::from).to_vec()
    };
    command(&mut app, "e");
    until(&mut app, "the pane to close", |app| {
        app.shown().pane_count() == 1
    });
    let text = notice(&app);
    assert!(
        text.contains("ended as soon as it started, with code 3"),
        "{text}"
    );
    finish(app);
}

const ASKS: &str = "X again, or holding it, closes \u{201c}";

/// A session with a shell and then an editor, which has the focus, in COMMAND.
fn with_editor() -> (Files, App, PaneId, PaneId) {
    let (files, mut app) = setup();
    let id = app.shown().id();
    let shell = shell_pane(&mut app, "shell");
    command(&mut app, "e");
    let editor = assert_editing(&mut app, id, &files.task("alpha"));
    app.mode = Mode::Command;
    (files, app, shell, editor)
}

#[test]
fn capital_x_on_an_editor_asks_first_and_other_input_takes_that_back() {
    let (_files, mut app, shell, editor) = with_editor();
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    end_at(&mut app, ms(0));
    let expected = format!("{ASKS}{NAME} TASK.md\u{201d}: changes that aren't saved are lost");
    assert_eq!(app.notice(ms(0)).unwrap(), expected);
    // A double press is not the answer.
    app.held.let_go();
    end_at(&mut app, ms(100));
    assert!(app.shown().pane(editor).is_some());
    app.held.let_go();
    key_at(&mut app, KeyCode::Char('?'), ms(200));
    assert!(app.notice(ms(200)).is_none());
    end_at(&mut app, ms(1000));
    assert!(app.shown().pane(editor).is_some(), "asked again");
    app.held.let_go();
    // Nor is it after the warning has gone.
    end_at(&mut app, ms(7000));
    assert!(app.shown().pane(editor).is_some());
    app.held.let_go();
    end_at(&mut app, ms(7600));
    assert!(app.shown().pane(editor).is_none());
    assert_eq!(focused(&app), shell);
    assert!(app.notice(ms(7600)).is_none());
    // A shell closes at once, after any other key.
    app.held.let_go();
    key_at(&mut app, KeyCode::Char('?'), ms(7700));
    end_at(&mut app, ms(9000));
    assert_eq!(app.shown().pane_count(), 1);
    finish(app);
}

#[test]
fn holding_capital_x_closes_an_editor_and_nothing_after_it() {
    for releases in [true, false] {
        let (_files, mut app, shell, editor) = with_editor();
        if releases {
            x_key(&mut app, 'i', KeyEventKind::Release, Instant::now());
        }
        let t0 = Instant::now();
        let mut closed = None;
        let mut ms = 0;
        while ms < 5000 {
            end_at(&mut app, t0 + Duration::from_millis(ms));
            if app.shown().pane(editor).is_none() {
                closed.get_or_insert(ms);
            }
            ms += if ms == 0 { 400 } else { 80 };
        }
        let closed = closed.expect("it closes");
        assert!((1000..1080).contains(&closed), "{closed}");
        assert!(app.shown().pane(shell).is_some(), "the shell is left");
        assert!(app.confirm_end.is_none());
        finish(app);
    }
}

#[test]
fn an_editor_that_ends_while_it_is_asked_about_takes_the_warning_with_it() {
    let (_files, mut app, shell, editor) = with_editor();
    let t0 = Instant::now();
    end_at(&mut app, t0);
    term(&app, editor).write(shell::end_echoing_program());
    until(&mut app, "the editor to close", |app| {
        app.shown().pane(editor).is_none()
    });
    assert!(app.confirm_end.is_none());
    assert_eq!(notice(&app), "");
    // `X` still held does nothing to the pane that has the focus now.
    for n in [400, 800, 1200, 1600] {
        end_at(&mut app, t0 + Duration::from_millis(n));
    }
    assert!(app.shown().pane(shell).is_some());
    finish(app);
}

#[test]
fn capital_x_on_the_row_of_a_hidden_editor_asks_too() {
    let (_files, mut app, _shell, editor) = with_editor();
    command(&mut app, "x");
    press(&mut app, '?', KeyModifiers::NONE);
    select_row(&mut app, |r| r.pane == Some(editor));
    let t0 = Instant::now();
    end_at(&mut app, t0);
    assert!(app.notice(t0).unwrap().starts_with(ASKS));
    assert_eq!(app.shown().hidden_panes().len(), 1);
    app.held.let_go();
    end_at(&mut app, t0 + REPEAT);
    assert!(app.shown().hidden_panes().is_empty());
    // Held on, it doesn't go on to the session, whose row is selected now.
    for n in [600, 900, 1300, 1700, 2100] {
        end_at(&mut app, t0 + Duration::from_millis(n));
    }
    assert!(app.confirm_end.is_none());
    assert_eq!(app.workspaces.len(), 1);
    finish(app);
}

#[test]
fn the_warning_on_ending_a_session_mentions_its_editors() {
    let (_files, mut app, ..) = with_editor();
    app.shown_mut().focus_orchestrator();
    command(&mut app, "X");
    let text = notice(&app);
    let end = "with Claude and 2 panes beside it; changes that aren't saved in 1 editor are lost";
    assert!(text.ends_with(end), "{text}");
    finish(app);
}

/// Also through the shell beside it: only an editor keeps the session.
#[test]
fn a_session_whose_claude_was_told_to_end_waits_for_its_editor() {
    let (_files, mut app, _shell, editor) = with_editor();
    let id = app.shown().id();
    let claude = claude(&app);
    app.shown_mut().focus_pane(claude);
    typed(&mut app, "");
    term(&app, claude).write(shell::end_echoing_program());
    until(&mut app, "Claude's exit", |app| {
        app.shown().term().exit_code() == Some(0)
    });
    app.tick();
    let waits = "the session ends when its editor is closed";
    assert!(notice(&app).ends_with(waits), "{}", notice(&app));
    assert!(app.session(id).is_some());
    let drawn = screen_text(&draw(&mut app, SCREEN));
    assert!(drawn.contains("exited (0)"), "{drawn}");

    // Said once.
    let later = Instant::now() + crate::notice::LIFETIME;
    app.tick();
    assert_eq!(app.notice(later), None);

    // The editor is typed into and told to end.
    app.shown_mut().focus_pane(editor);
    app.mode = Mode::Insert;
    term(&app, editor).write(shell::end_echoing_program());
    until(&mut app, "the session's end", |app| {
        app.session(id).is_none()
    });
    assert_eq!(app.mode, Mode::Command);
    finish(app);
}

#[test]
fn quitting_with_an_editor_open_takes_a_second_q() {
    let (_files, mut app, ..) = with_editor();
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    let q = |app: &mut App, n| key_at(app, KeyCode::Char('q'), ms(n));
    x_key(&mut app, 'i', KeyEventKind::Release, ms(0));
    q(&mut app, 0);
    assert_eq!(
        app.notice(ms(0)).unwrap(),
        "q again quits: 1 editor is open, and changes that aren't saved are lost"
    );
    // Held, however long.
    for n in [500, 900, 1900, 2900, 3900, 4900, 5900, 6900] {
        q(&mut app, n);
    }
    assert!(!app.should_quit());
    app.held.let_go();
    // Anything else takes it back.
    key_at(&mut app, KeyCode::Char('?'), ms(12_000));
    q(&mut app, 13_000);
    app.held.let_go();
    q(&mut app, 13_100);
    assert!(!app.should_quit(), "a double press");
    app.held.let_go();
    // `X` does not answer it.
    app.shown_mut().focus_orchestrator();
    end_at(&mut app, ms(14_000));
    app.held.let_go();
    q(&mut app, 15_000);
    assert!(!app.should_quit());
    app.held.let_go();
    q(&mut app, 15_600);
    assert!(app.should_quit());
    finish(app);
}

#[test]
fn hidden_editors_count_for_q_and_without_any_it_quits_at_once() {
    let (_files, mut app) = setup();
    let first = app.shown().id();
    select_task(&mut app, "ida");
    e(&mut app);
    command(&mut app, "x");
    press(&mut app, '?', KeyModifiers::NONE);
    select_task(&mut app, "idb");
    e(&mut app);
    select(&mut app, first);
    press(&mut app, 'x', KeyModifiers::NONE);
    app.held.let_go();
    assert_eq!((app.hidden_count(), editors(&app)), (1, 2));
    press(&mut app, 'q', KeyModifiers::NONE);
    assert!(!app.should_quit());
    assert!(
        notice(&app).contains("2 editors are open"),
        "{}",
        notice(&app)
    );
    finish(app);

    let (_files, mut app) = setup();
    shell_pane(&mut app, "shell");
    command(&mut app, "q");
    assert!(app.should_quit());
    finish(app);
}

#[test]
fn the_hints_have_e_where_it_applies() {
    let (_files, mut app) = setup();
    let first = app.shown().id();
    let narrow = Rect::new(0, 0, 80, 40);
    let wide = Rect::new(0, 0, 200, 40);
    let hints = |app: &mut App, screen: Rect| {
        let terminal = draw(app, screen);
        line(&terminal, screen.height - 1)
    };
    // Claude's pane: after what has to fit in 80 columns, which is counted without the double tap.
    app.set_bare_modifiers(BareModifiers::NotReported("test"), Instant::now());
    // That shows a notice, which would take the place of the hints.
    app.notices = Notices::default();
    app.mode = Mode::Command;
    let text = hints(&mut app, narrow);
    assert!(text.contains("hjkl ^d^u move"), "{text}");
    assert!(hints(&mut app, wide).contains("e edit"));
    select_task(&mut app, "idb");
    let text = hints(&mut app, narrow);
    assert!(text.contains("v read · i insert"), "{text}");
    assert!(hints(&mut app, wide).contains("e edit"));
    // An agent without a task has no file.
    let agent = open(&mut app);
    select(&mut app, agent);
    assert!(!hints(&mut app, wide).contains("e edit"));
    select(&mut app, first);
    enter(&mut app);
    // The viewer over the main area, and in a pane.
    select_task(&mut app, "ida");
    press(&mut app, 'v', KeyModifiers::NONE);
    app.held.let_go();
    // Nothing gives way for it: in 80 columns it is cut off.
    assert!(hints(&mut app, narrow).contains("q quit"));
    assert!(hints(&mut app, wide).contains("q quit · e edit"));
    press(&mut app, 'v', KeyModifiers::NONE);
    app.held.let_go();
    app.sidebar_focused = false;
    command(&mut app, "v");
    // Nothing gives way for it: in 80 columns it is cut off.
    assert!(hints(&mut app, narrow).contains("q quit"));
    assert!(hints(&mut app, wide).contains("q quit · e edit"));
    // An editor.
    command(&mut app, "e");
    app.mode = Mode::Command;
    assert!(hints(&mut app, narrow).contains("X close"));

    // Without a task there is no file.
    open(&mut app);
    app.mode = Mode::Command;
    assert!(!hints(&mut app, wide).contains("e edit"));
    finish(app);
}

/// Opens the real Microsoft Edit, if it is there, and quits it with `Ctrl-q`. Not run in CI:
/// `cargo test real_edit -- --ignored`.
#[test]
#[ignore = "needs Microsoft Edit"]
fn real_edit_shows_the_file_and_can_be_quit() {
    if program::find("edit").is_none() {
        eprintln!("there is no edit here: nothing checked");
        return;
    }
    let (files, mut app) = setup();
    app.config.editor = vec!["edit".into()];
    let file = files.task("alpha");
    fs::write(&file, "# Wombats in the hedge\n").unwrap();
    command(&mut app, "e");
    let (_, pane) = editor_of(&app, &file).unwrap_or_else(|| panic!("{}", notice(&app)));
    draw(&mut app, SCREEN);
    wait_for(&mut app, pane, "Wombats in the hedge");
    wait_for(&mut app, pane, "TASK.md");
    assert_eq!(app.mode, Mode::Insert);
    press(&mut app, 'q', KeyModifiers::CONTROL);
    until(&mut app, "edit to quit", |app| {
        app.shown().pane(pane).is_none()
    });
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "# Wombats in the hedge\n"
    );
    assert_ne!(app.shown().term().status(), Status::Exited);
    finish(app);
}
